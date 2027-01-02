use super::super::{AgentRunner, ChatSession, PendingMessage, MAX_AGENT_EVENTS_PER_CHAT_POLL};
use crate::events::mpsc::TryRecvError;
use crate::{
    diagnostic_agent_stalled, diagnostic_agent_transport_problem, diagnostic_line,
    mutator_panic_detail, refused_dispatch_state, response_has_stalled,
    transport_observation_is_current, unsent_when_stopped_message, AgentEvent, AgentPollBudget,
    ChatStatus, ConversationCore, MessageDisposition, ProviderDeliveryEvidence, TranscriptRecord,
};
use anyhow::{Context, Result};
use serde_json::Value;
use std::sync::Arc;

impl ChatSession {
    /// Agent leads its process group and PID namespace so one kill ends its subtree; broker jobs
    /// (`make check`/diagnostics) are children of the chat host, so explicit Stop cancels active
    /// non-preview attempts via the broker directly. Processes are killed before any lock wait;
    /// explicit Stop also calls `retire_outbox_after_stop` (a surviving queue would auto-start the
    /// next host, whereas guardian retirement leaves it), and mixed chats return to waiting with
    /// their three sibling contexts untouched.
    #[cfg(test)]
    pub(in crate::host::runtime) fn stop(&mut self, chat: &mut ConversationCore, explicit: bool) {
        self.stop_with_claim(chat, explicit, None);
    }

    pub(in crate::host::runtime) fn stop_with_claim(
        &mut self,
        chat: &mut ConversationCore,
        explicit: bool,
        claim: Option<&crate::WorkspaceLifecycleClaim>,
    ) {
        if let Some(runner) = self.runner.as_mut() {
            runner.client.stop();
        }
        if explicit {
            if let Some(inspector) = self.build_broker.vm_gateway().gate_inspector.as_ref() {
                inspector.clear_owed_completion(None);
                if let Some(running) = self.build_broker.active_gate() {
                    let is_preview = running
                        .diagnostic
                        .as_ref()
                        .and_then(crate::DiagnosticOperation::kind)
                        == Some(crate::BuildRequestKind::PreviewBuild);
                    if !is_preview {
                        let _ = inspector.cancel(&running.attempt_id);
                    }
                }
            }
            if let Err(error) = self
                .ownership
                .store
                .clear_subagent_handoff(&self.workspace.identity)
            {
                chat.fail(format!(
                    "Could not cancel the subagent limit handoff: {error:#}"
                ));
            }
            self.subagent_handoff = None;
            self.subagent_handoff_recovered = false;
        }
        // Explicit Stop closes the provider wait on disk too; leaving it open would let a window
        // count the chat for handover before the next host closes it on startup, whereas retirement
        // leaves it for the next host.
        if explicit {
            chat.end_usage_limit(crate::host::stop::STOPPED_PROVIDER_WAIT_MESSAGE.to_owned());
        }
        chat.clear_usage_limit();
        let mixed_model = self
            .runner
            .as_ref()
            .and_then(|runner| self.roster.is_some().then_some(runner.identity.model));
        // Agent processes are already killed above before `retire_outbox_after_stop` takes the save
        // lock, so a stopped program cannot block Stop. Crash recovery is safe because the Stop
        // receipt is already durable and the next host finishes retiring the queue before starting
        // a provider.
        if explicit {
            match self.retire_outbox_after_stop(chat, claim) {
                Ok(0) => {}
                Ok(written) => {
                    chat.apply_and_record(TranscriptRecord::System {
                        text: unsent_when_stopped_message(written),
                        at_unix_ms: None,
                    });
                }
                Err(error) => chat.fail(format!(
                    "Could not give up the messages this chat's agent had not taken: {error:#}"
                )),
            }
        }
        // Terminating a scripted first turn kills its sandbox subtree while keeping its durable
        // turn record so a later host handles any half-applied worktree uniformly by handing it to
        // the model.
        if let Some(turn) = self.scripted_turn.as_mut() {
            turn.terminate();
            let program = turn.program.description();
            self.scripted_turn = None;
            self.retains_dormant_build = false;
            chat.apply_and_record(crate::TranscriptRecord::System {
                text: if explicit {
                    format!("You stopped {program} before it finished.")
                } else {
                    format!("{} stopped with this window.", crate::capitalized(program))
                },
                at_unix_ms: None,
            });
            if explicit {
                chat.clear_provider_work();
                chat.status = ChatStatus::Failed(format!("you stopped {program}"));
            }
        }
        let Some(runner) = self.runner.as_mut() else {
            return;
        };
        if let crate::AgentClient::Codex(client) = &mut runner.client {
            if let Some(account) = &mut client.account {
                if let Err(error) = account.cancel_automatic_fallback() {
                    chat.fail(format!(
                        "Could not save the stopped account handover: {error:#}"
                    ));
                }
            }
        } else if let crate::AgentClient::Gemini(client) = &mut runner.client {
            if let Some(account) = &mut client.account {
                if let Err(error) = account.cancel_automatic_fallback() {
                    chat.fail(format!(
                        "Could not save the stopped account handover: {error:#}"
                    ));
                }
            }
        }
        if runner.stream_ended {
            runner.terminate(chat);
            return;
        }
        runner.terminate(chat);
        match mixed_model {
            Some(model) => chat.note_mixed_agent_ended(model, "you stopped it"),
            None => chat.note_stopped(),
        }
    }

    /// Give up the agent process a mixed chat is done with, so the next model
    /// handed the turn can have the worktree to itself.
    pub(in crate::host::runtime) fn release_mixed_runner(
        &mut self,
        chat: &mut ConversationCore,
    ) -> Result<bool> {
        self.release_runner(chat)
    }

    /// Give up whichever provider currently owns this chat's worktree. A
    /// mixed handover and a prepared-opening retarget share this process
    /// fence even though only the latter changes the chat's durable agent.
    pub(in crate::host::runtime) fn release_runner(
        &mut self,
        chat: &mut ConversationCore,
    ) -> Result<bool> {
        let Some(runner) = self.runner.as_mut() else {
            return Ok(true);
        };
        let already_stopping = runner.termination_started();
        runner.terminate(chat);
        chat.clear_provider_work();
        if !already_stopping {
            return Ok(false);
        }
        self.poll_terminated_runner()
    }

    /// Prove a SIGKILLed provider has exited while retaining exact `Child` ownership so no
    /// background waiter consumes the proof first; required before a replacement enters the
    /// worktree or the host publishes inactive ownership.
    pub(in crate::host::runtime) fn poll_terminated_runner(&mut self) -> Result<bool> {
        let Some(runner) = self.runner.as_mut() else {
            return Ok(true);
        };
        runner.poll_terminated()
    }

    /// Wait until a terminated runner has been reaped and every output pipe
    /// writer has closed, matching the host loop's fenced-termination fence
    /// without asserting on a single nonblocking poll.
    #[cfg(test)]
    pub(in crate::host::runtime) fn wait_for_terminated_runner(&mut self) -> Result<()> {
        let Some(runner) = self.runner.as_mut() else {
            return Ok(());
        };
        runner.wait_terminated()
    }

    pub fn poll_agent(
        &mut self,
        chat: &mut ConversationCore,
        budget: &mut AgentPollBudget,
        blocked_on_consent: bool,
    ) -> Result<bool> {
        let Some(mut runner) = self.runner.take() else {
            return Ok(false);
        };
        // A portal handoff owns output draining after it stops execution.
        // Its end marker must not become an ordinary provider-exit failure.
        if runner.stream_ended || runner.termination_started() {
            self.runner = Some(runner);
            return Ok(false);
        }
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.poll_runner(&mut runner, chat, budget, blocked_on_consent)
        }));
        let mut outcome = match outcome {
            Ok(outcome) => outcome,
            Err(payload) => {
                let detail = mutator_panic_detail(payload.as_ref());
                let _ = diagnostic_line(format!(
                    "mutator_agent_event_panicked chat={} backend={} reason={}\n",
                    self.workspace.identity,
                    runner.identity.backend.diagnostic_name(),
                    serde_json::to_string(detail).unwrap_or_default()
                ));
                // Never continue a half-mutated projection after a panic across transcript/outbox
                // boundaries: restore `self.runner` for ordered Drop teardown and resume unwinding
                // so the supervisor reconstructs from durable state.
                self.runner = Some(runner);
                std::panic::resume_unwind(payload);
            }
        };
        if chat.transcript_durability_problem().is_some() {
            self.runner = Some(runner);
            return outcome;
        }
        if self.note_review_turn_failure(&runner, chat) {
            if let Ok(changed) = &mut outcome {
                *changed = true;
            }
        }
        if self.review_provider_spent && runner.delivery_in_flight.is_none() {
            runner.terminate(chat);
            if let Ok(changed) = &mut outcome {
                *changed = true;
            }
        }
        // In a mixed chat, one model's process exit leaves the transcript, worktree, and its other
        // nine contexts intact and returns the chat to waiting for a handover rather than back to
        // the store.
        let mixed_model = self.roster.is_some().then_some(runner.identity.model);
        match mixed_model {
            Some(model) if runner.stream_ended => {
                chat.note_mixed_agent_ended(model, "its process ended");
                // Keep a dead mixed runner in `self.runner` when `pending` is non-empty until the
                // host replaces it from the sidecar; dropping it here makes snapshots and
                // retirement checks falsely report an empty queue.
                if !runner.pending.is_empty() {
                    self.runner = Some(runner);
                }
            }
            _ => self.runner = Some(runner),
        }
        if let Some(notice) = self.unknown_dispatch_notice() {
            if !matches!(&chat.status, ChatStatus::Failed(existing) if existing == &notice) {
                chat.fail(notice);
                if let Ok(changed) = &mut outcome {
                    *changed = true;
                }
            }
        }
        outcome
    }

    /// Record a Quarantine review turn failure (from `poll_agent` or drained tail): mark provider
    /// spent, hold auto-recovery until user input, and record the stop sentence once when
    /// `ChatStatus::Failed` is reached without active client recovery.
    fn note_review_turn_failure(
        &mut self,
        runner: &AgentRunner,
        chat: &mut ConversationCore,
    ) -> bool {
        let mut changed = false;
        if std::mem::take(&mut chat.review_turn_failed) {
            self.review_provider_spent = true;
            self.review_waits_for_person = true;
        }
        if chat.quarantine_review
            && !self.review_provider_spent
            && matches!(chat.status, ChatStatus::Failed(_))
            && !runner.client.account_recovery_requested()
        {
            self.review_provider_spent = true;
            self.review_waits_for_person = true;
            chat.apply_and_record(TranscriptRecord::System {
                text: crate::conversation::REVIEW_STOPPED_SENTENCE.to_owned(),
                at_unix_ms: None,
            });
            changed = true;
        }
        changed
    }

    /// Advance an outbox entry only after writer flush and provider turn evidence are both
    /// observed; durable commit precedes popping the in-memory queue, and the stable delivery ID
    /// keeps a replayed ack from advancing the next item.
    fn commit_provider_delivery(
        &mut self,
        runner: &mut AgentRunner,
        chat: &mut ConversationCore,
    ) -> bool {
        let Some(delivery) = runner.delivery_in_flight.clone() else {
            return false;
        };
        if !delivery.writer_written || !delivery.provider_evidence {
            return false;
        }
        let Some(message) = runner.pending.front().cloned() else {
            runner.delivery_in_flight = None;
            return true;
        };
        if message.outbox_id() != Some(delivery.outbox_id.as_str()) {
            // Recovery replay after the preceding commit already popped this
            // exact item. Clear only its stable delivery token; the new front
            // has a different ID and is never touched by the old ack.
            runner.delivery_in_flight = None;
            return true;
        }
        // A newly assigned backend conversation must itself be durable before
        // the message that opened it can be spent.
        if runner.client.session().is_some() && !runner.session_recorded {
            if let Err(error) = self.record_runner_session(runner) {
                if !runner.session_problem_reported {
                    runner.session_problem_reported = true;
                    chat.apply_and_record(TranscriptRecord::System {
                        text: format!(
                            "Error: this chat's backend conversation could not be recorded, so \
                             provider delivery is paused and will retry: {error:#}"
                        ),
                        at_unix_ms: None,
                    });
                    return true;
                }
                return false;
            }
        }
        if let PendingMessage::Handover {
            item, model, fed, ..
        } = &message
        {
            if let Err(error) = self.note_fed(*model, *fed, item) {
                if !delivery.problem_reported {
                    chat.apply_and_record(TranscriptRecord::System {
                        text: format!(
                            "Error: {} received this conversation, but that fed boundary could \
                             not be recorded. Delivery is paused and will retry without skipping \
                             context: {error:#}",
                            model.full_label()
                        ),
                        at_unix_ms: None,
                    });
                    if let Some(delivery) = runner.delivery_in_flight.as_mut() {
                        delivery.problem_reported = true;
                    }
                    return true;
                }
                return false;
            }
        }
        if delivery.disposition == MessageDisposition::Steer {
            self.note_steered_into_a_mixed_turn(chat, runner.identity.model, &message);
        }
        if let Err(error) = self.store_runner_pending_messages(runner, 1) {
            if !delivery.problem_reported {
                chat.apply_and_record(TranscriptRecord::System {
                    text: format!(
                        "Error: the provider accepted a stored message, but its durable outbox \
                         could not advance. Delivery is paused and the commit will retry: \
                         {error:#}"
                    ),
                    at_unix_ms: None,
                });
                if let Some(delivery) = runner.delivery_in_flight.as_mut() {
                    delivery.problem_reported = true;
                }
                return true;
            }
            return false;
        }
        runner.pending.pop_front();
        runner.delivery_in_flight = None;
        let _ = diagnostic_line(format!(
            "mutator_pending_submit_accepted chat={} delivery={} bytes={}\n",
            self.workspace.identity,
            delivery.id,
            message.text().len()
        ));
        true
    }

    /// Correlate responses before decoders clear request IDs (shared by polling and final-output
    /// drain): refusals must be durable before decoding, and acceptance proves consumption even if
    /// optional fields fail to decode.
    fn observe_provider_delivery(
        &mut self,
        runner: &mut AgentRunner,
        message: &Value,
    ) -> Result<ProviderDeliveryEvidence> {
        let evidence = if let Some(delivery) = &runner.delivery_in_flight {
            runner
                .client
                .delivery_evidence(Some(delivery.disposition), message)
        } else {
            ProviderDeliveryEvidence::None
        };
        match evidence {
            ProviderDeliveryEvidence::Accepted => {
                if let Some(delivery) = runner.delivery_in_flight.as_mut() {
                    delivery.provider_evidence = true;
                }
            }
            ProviderDeliveryEvidence::SubmitRefused | ProviderDeliveryEvidence::SteerRefused => {
                if let Some(delivery) = runner.delivery_in_flight.clone() {
                    let state = refused_dispatch_state(evidence)
                        .context("refusal evidence omitted its dispatch state")?;
                    self.transition_runner_front_dispatch_state(
                        runner,
                        &delivery.outbox_id,
                        state,
                    )?;
                    let _ = diagnostic_line(format!(
                        "mutator_pending_submit_refused chat={} delivery={} state={state:?}\n",
                        self.workspace.identity, delivery.id,
                    ));
                }
                runner.delivery_in_flight = None;
            }
            ProviderDeliveryEvidence::None => {}
        }
        Ok(evidence)
    }

    fn observe_writer_delivery(
        &mut self,
        runner: &mut AgentRunner,
        chat: &mut ConversationCore,
        delivery_id: u64,
    ) -> bool {
        if let Some(delivery) = runner.delivery_in_flight.as_mut() {
            if delivery.id == delivery_id {
                delivery.writer_written = true;
                return self.commit_provider_delivery(runner, chat);
            }
        }
        // An old acknowledgement never advances a different queue entry.
        false
    }

    /// Portals arrive independently of stdout and may stop a provider before polling adopts
    /// preceding acks; drain final output and commit proven deliveries before releasing the runner
    /// so consumed handovers never remain queued.
    pub(in crate::host::runtime) fn stop_and_drain_output(
        &mut self,
        chat: &mut ConversationCore,
    ) -> Result<bool> {
        let Some(mut runner) = self.runner.take() else {
            return Ok(true);
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.drain_stopped_runner(&mut runner, chat)
        }));
        // A failed durable commit keeps the exact evidence for retry,
        // even after the output stream ended. Unproven work stays queued.
        let commit_pending = runner
            .delivery_in_flight
            .as_ref()
            .is_some_and(|delivery| delivery.writer_written && delivery.provider_evidence);
        self.runner = Some(runner);
        match outcome {
            Ok(result) => result.map(|drained| drained && !commit_pending),
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    fn drain_stopped_runner(
        &mut self,
        runner: &mut AgentRunner,
        chat: &mut ConversationCore,
    ) -> Result<bool> {
        runner.client.stop();
        self.commit_provider_delivery(runner, chat);
        if Self::stopped_output_is_drained(runner) {
            return Ok(true);
        }
        let mut budget = AgentPollBudget::for_ui_turn();
        while budget.has_room() {
            let queued = match runner
                .pending_event
                .clone()
                .map(Ok)
                .unwrap_or_else(|| runner.client.events().try_recv_queued().map(Arc::new))
            {
                Ok(queued) => queued,
                Err(TryRecvError::Empty) => return Ok(false),
                Err(TryRecvError::Disconnected) => {
                    runner.terminate(chat);
                    return Ok(true);
                }
            };
            runner
                .pending_event
                .get_or_insert_with(|| Arc::clone(&queued));
            budget.consume();
            match &queued.event {
                AgentEvent::Message { bytes, .. } => {
                    let message: Value = serde_json::from_slice(bytes)?;
                    self.observe_provider_delivery(runner, &message)?;
                    // Retain output, but never answer an interaction request
                    // to a process we already stopped.
                    let request = (message.get("method").is_some() && message.get("id").is_some())
                        || message.get("type").and_then(Value::as_str) == Some("control_request");
                    if !request {
                        if let Err(error) =
                            runner
                                .client
                                .handle_message(message, chat, self.id, runner.turn_epoch)
                        {
                            chat.fail(format!(
                                "Could not retain the agent's final output: {error:#}"
                            ));
                        }
                        self.note_review_turn_failure(runner, chat);
                    }
                    self.commit_provider_delivery(runner, chat);
                }
                AgentEvent::InputWritten { delivery_id } => {
                    self.observe_writer_delivery(runner, chat, *delivery_id);
                }
                AgentEvent::Ended => {
                    runner.terminate(chat);
                }
                // Killing the provider can cut its last frame or break a
                // writer. Neither proves that the reader delivered all output.
                AgentEvent::Failed(_) | AgentEvent::TransportProblem { .. } => {}
            }
            runner.pending_event = None;
            if chat.transcript_durability_problem().is_some() {
                return Ok(false);
            }
            if Self::stopped_output_is_drained(runner) {
                return Ok(true);
            }
        }
        runner.client.events().continue_if_ready();
        Ok(false)
    }

    fn stopped_output_is_drained(runner: &AgentRunner) -> bool {
        // The stdout end marker can precede the independent writer's ack.
        // A correlated response proves that writer is on its way; keep
        // draining until its ack and the durable commit have both arrived.
        runner.stream_ended
            && runner
                .delivery_in_flight
                .as_ref()
                .is_none_or(|delivery| !delivery.provider_evidence)
    }

    fn poll_runner(
        &mut self,
        runner: &mut AgentRunner,
        chat: &mut ConversationCore,
        budget: &mut AgentPollBudget,
        blocked_on_consent: bool,
    ) -> Result<bool> {
        let backend = runner.identity.backend;
        let label = backend.label();
        let mut changed = self.commit_provider_delivery(runner, chat);
        if chat.transcript_durability_problem().is_some() {
            return Ok(changed);
        }
        let mut processed = 0;
        loop {
            if processed >= MAX_AGENT_EVENTS_PER_CHAT_POLL || !budget.has_room() {
                runner.client.events().continue_if_ready();
                return Ok(changed);
            }
            match runner
                .pending_event
                .clone()
                .map(Ok)
                .unwrap_or_else(|| runner.client.events().try_recv_queued().map(Arc::new))
            {
                Ok(queued) => {
                    // Hold the global byte reservation through JSON parsing and transcript adoption
                    // by installing it in `runner.pending_event` before fallible work, so a
                    // recovered frontend retries cleanly on unwind.
                    runner
                        .pending_event
                        .get_or_insert_with(|| Arc::clone(&queued));
                    match &queued.event {
                        AgentEvent::Message { bytes, observed_at } => {
                            processed += 1;
                            budget.consume();
                            let message: Value = match serde_json::from_slice(bytes) {
                                Ok(message) => message,
                                Err(error) => {
                                    let error = runner.ended_failure(format!(
                                        "{label} emitted JSON that could not be retained: {error}"
                                    ));
                                    if runner.client.turn_active() {
                                        chat.fail_turn(runner.turn_epoch, error);
                                    } else {
                                        chat.fail(error);
                                    }
                                    chat.interrupt_provider_activity_turn(
                                        runner.identity.model,
                                        runner.turn_epoch,
                                    )?;
                                    runner.client.clear_turn();
                                    runner.last_turn_activity_at = None;
                                    runner.end_stream(chat);
                                    runner.pending_event = None;
                                    return Ok(true);
                                }
                            };
                            let turn_was_active = runner.client.turn_active();
                            let turn_activity =
                                turn_was_active && runner.client.is_turn_activity(&message);
                            // A steer can be answered after `turn/completed` (completion ends the
                            // turn, not the delivery), so correlate its ack via
                            // `observe_provider_delivery` before the handler clears the request ID.
                            let delivery_evidence =
                                match self.observe_provider_delivery(runner, &message) {
                                    Ok(evidence) => evidence,
                                    Err(error) => {
                                        chat.fail(format!(
                                            "The provider refused the stored message, but its \
                                             paused state could not be recorded: {error:#}"
                                        ));
                                        // Keep this response and its correlation
                                        // until the durable transition succeeds.
                                        return Ok(true);
                                    }
                                };
                            let terminal =
                                turn_activity && runner.client.is_terminal_turn_message(&message);
                            let status_evidence_is_current = runner
                                .latest_status_evidence_at
                                .is_none_or(|latest| *observed_at >= latest);
                            let status_before = chat.status.clone();
                            if turn_activity {
                                runner.last_turn_activity_at = Some(
                                    runner
                                        .last_turn_activity_at
                                        .map_or(*observed_at, |previous| {
                                            previous.max(*observed_at)
                                        }),
                                );
                                runner.last_protocol_evidence_at = Some(
                                    runner
                                        .last_protocol_evidence_at
                                        .map_or(*observed_at, |previous| {
                                            previous.max(*observed_at)
                                        }),
                                );
                                if status_evidence_is_current {
                                    runner.latest_status_evidence_at = Some(*observed_at);
                                    // Claude and Gemini emit metadata and synthetic error banners
                                    // here, and Pi its compaction, so require their decoders to
                                    // identify real model output before retiring a usage wait.
                                    if !terminal
                                        && !(matches!(
                                            runner.identity.backend,
                                            crate::Backend::Claude
                                                | crate::Backend::Gemini
                                                | crate::Backend::Pi
                                        ) && chat.usage_limit.is_some())
                                    {
                                        chat.note_turn_activity(runner.turn_epoch);
                                    }
                                }
                            }
                            let handled = if let Err(error) = runner.client.handle_message(
                                message,
                                chat,
                                self.id,
                                runner.turn_epoch,
                            ) {
                                if runner.client.turn_active() {
                                    chat.fail_turn(runner.turn_epoch, format!("{error:#}"));
                                    chat.interrupt_provider_activity_turn(
                                        runner.identity.model,
                                        runner.turn_epoch,
                                    )?;
                                    runner.client.clear_turn();
                                } else {
                                    chat.fail(format!("{error:#}"));
                                }
                                false
                            } else {
                                true
                            };
                            // Question-reply turns already carry their turn number; any other new
                            // turn began without this window asking is the agent's own and takes
                            // the next number.
                            let question_turn = runner.observe_question_turn(chat);
                            if handled
                                && !question_turn
                                && !turn_was_active
                                && runner.client.turn_active()
                            {
                                if let Err(error) = runner.begin_unprompted_turn(chat, *observed_at)
                                {
                                    let _ = diagnostic_line(format!(
                                        "mutator_unprompted_turn_unfenced chat={} epoch={} \
                                         reason={}\n",
                                        self.workspace.identity,
                                        runner.turn_epoch,
                                        serde_json::to_string(&format!("{error:#}"))
                                            .unwrap_or_default()
                                    ));
                                }
                            }
                            if turn_activity
                                && !terminal
                                && !status_evidence_is_current
                                && runner.client.turn_active()
                                && !matches!(chat.status, ChatStatus::Failed(_))
                            {
                                chat.status = status_before;
                            }
                            // Record a Codex agent's thread identity as soon as it arrives; until
                            // persisted, no later process can resume the conversation.
                            if let Err(error) = self.record_runner_session(runner) {
                                if !runner.session_problem_reported {
                                    runner.session_problem_reported = true;
                                    chat.apply_and_record(TranscriptRecord::System {
                                        text: format!(
                                            "Error: this chat's backend conversation could not be \
                                     recorded, so no later window can resume it: {error:#}"
                                        ),
                                        at_unix_ms: None,
                                    });
                                }
                            }
                            if delivery_evidence == ProviderDeliveryEvidence::Accepted {
                                // Commit on correlated acceptance even if optional fields failed to
                                // decode, so a consumed operation is never replayed.
                                self.commit_provider_delivery(runner, chat);
                            }
                            // Only this correlated refusal proves the original
                            // input never arrived. Keep its outbox identity
                            // for the replacement account. An accepted turn
                            // instead continues from its existing history.
                            if handled
                                && delivery_evidence == ProviderDeliveryEvidence::SubmitRefused
                                && chat.status == ChatStatus::ModelAccessLimited
                            {
                                let id = runner
                                    .pending
                                    .front()
                                    .and_then(PendingMessage::outbox_id)
                                    .context("the refused model request lost its outbox item")?
                                    .to_owned();
                                self.transition_runner_front_dispatch_state(
                                    runner,
                                    &id,
                                    crate::ProviderDispatchState::Ready,
                                )?;
                            }
                            self.rearm_retry_after_turn(runner)?;
                            changed = true;
                        }
                        AgentEvent::TransportProblem {
                            detail,
                            turn_epoch,
                            observed_at,
                        } => {
                            processed += 1;
                            budget.consume();
                            if transport_observation_is_current(
                                runner.turn_epoch,
                                runner.client.turn_active(),
                                runner.last_protocol_evidence_at,
                                runner.latest_status_evidence_at,
                                *turn_epoch,
                                *observed_at,
                            ) && !matches!(chat.status, ChatStatus::Failed(_))
                            {
                                diagnostic_agent_transport_problem(self.id, backend, detail)?;
                                runner.last_turn_activity_at = Some(
                                    runner
                                        .last_turn_activity_at
                                        .map_or(*observed_at, |previous| {
                                            previous.max(*observed_at)
                                        }),
                                );
                                runner.latest_status_evidence_at = Some(*observed_at);
                                chat.note_transport_problem(runner.turn_epoch, detail);
                                changed = true;
                            }
                        }
                        AgentEvent::InputWritten { delivery_id } => {
                            processed += 1;
                            budget.consume();
                            changed |= self.observe_writer_delivery(runner, chat, *delivery_id);
                        }
                        AgentEvent::Failed(error) => {
                            budget.consume();
                            let error =
                                runner.ended_failure(runner.client.ended_detail(error.clone()));
                            // If the chat is already in a provider wait, a subsequent process exit
                            // (e.g., CLI exiting after broken login) is expected: keep the wait
                            // state so the wait machinery spawns a replacement on resume, and log
                            // the detail to diagnostics.
                            if chat.status.waits_for_provider() {
                                let _ = diagnostic_line(format!(
                                    "mutator_provider_ended_during_wait chat={} backend={} \
                                     reason={}\n",
                                    self.workspace.identity,
                                    backend.diagnostic_name(),
                                    serde_json::to_string(&error).unwrap_or_default()
                                ));
                            } else if runner.client.turn_active() {
                                chat.fail_turn(runner.turn_epoch, error);
                            } else {
                                chat.fail(error);
                            }
                            chat.interrupt_provider_activity_turn(
                                runner.identity.model,
                                runner.turn_epoch,
                            )?;
                            runner.client.clear_turn();
                            runner.last_turn_activity_at = None;
                            runner.end_stream(chat);
                            runner.pending_event = None;
                            return Ok(true);
                        }
                        AgentEvent::Ended => {
                            budget.consume();
                            if chat.status.waits_for_provider() {
                                let _ = diagnostic_line(format!(
                                    "mutator_provider_ended_during_wait chat={} backend={}\n",
                                    self.workspace.identity,
                                    backend.diagnostic_name(),
                                ));
                            } else if !matches!(chat.status, ChatStatus::Failed(_)) {
                                let error = runner.ended_failure(
                                    runner
                                        .client
                                        .ended_detail(format!("{label} closed its output stream")),
                                );
                                if runner.client.turn_active() {
                                    chat.fail_turn(runner.turn_epoch, error);
                                } else {
                                    chat.fail(error);
                                }
                            }
                            chat.interrupt_provider_activity_turn(
                                runner.identity.model,
                                runner.turn_epoch,
                            )?;
                            runner.client.clear_turn();
                            runner.last_turn_activity_at = None;
                            runner.end_stream(chat);
                            runner.pending_event = None;
                            return Ok(true);
                        }
                    }
                    runner.pending_event = None;
                    // A failed append or sync poisons the recorder at the first uncertain
                    // durability boundary; return immediately without consuming another event so
                    // the host stops the process tree and validates a fresh recorder first.
                    if chat.transcript_durability_problem().is_some() {
                        return Ok(true);
                    }
                }
                Err(TryRecvError::Empty) => {
                    changed |= self.rearm_retry_after_turn(runner)?;
                    if !runner.client.turn_active() {
                        runner.last_turn_activity_at = None;
                    } else if blocked_on_consent || runner.client.awaits_tool_results() {
                        // Reset `last_turn_activity_at` while waiting on a consent/prepare-chat
                        // card or running tools, so expected silence is not misreported as a stall
                        // (which would end the working state a card press needs); the stall clock
                        // resumes on decision or last tool result.
                        runner.last_turn_activity_at = Some(seeddesk_core::clock::behaviour());
                    } else if runner.last_turn_activity_at.is_some_and(|activity| {
                        response_has_stalled(
                            &chat.status,
                            seeddesk_core::clock::behaviour_since(activity),
                        )
                    }) {
                        diagnostic_agent_stalled(self.id, backend)?;
                        runner.latest_status_evidence_at = Some(seeddesk_core::clock::behaviour());
                        chat.note_response_stall(runner.turn_epoch);
                        changed = true;
                    }
                    return Ok(changed);
                }
                Err(TryRecvError::Disconnected) => {
                    if chat.status.waits_for_provider() {
                        let _ = diagnostic_line(format!(
                            "mutator_provider_ended_during_wait chat={} backend={}\n",
                            self.workspace.identity,
                            backend.diagnostic_name(),
                        ));
                    } else if !matches!(chat.status, ChatStatus::Failed(_)) {
                        let error = runner.ended_failure(
                            runner
                                .client
                                .ended_detail(format!("{label} reader stopped")),
                        );
                        if runner.client.turn_active() {
                            chat.fail_turn(runner.turn_epoch, error);
                        } else {
                            chat.fail(error);
                        }
                    }
                    chat.interrupt_provider_activity_turn(
                        runner.identity.model,
                        runner.turn_epoch,
                    )?;
                    runner.client.clear_turn();
                    runner.last_turn_activity_at = None;
                    runner.end_stream(chat);
                    return Ok(true);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::host::runtime::test_support::*;
    use crate::tests_prelude::*;

    #[test]
    fn completed_turn_keeps_correlating_its_outstanding_steer_response() {
        for refused in [true, false] {
            let (_temporary, mut host, mut chat) =
                test_hosted_single_chat_for(1906, AgentModel::CodexSol);
            let identity = host.session.workspace.identity.clone();
            let agent_identity = AgentIdentity::of_chat(chat.agent, &identity)
                .unwrap()
                .unwrap();
            let mut client =
                AgentClient::Codex(CodexClient::resumed_test_client("finished-thread"));
            client
                .handle_message(
                    json!({"method": "turn/started", "params": {"threadId": "finished-thread",
                    "turn": {"id": "finished-turn", "status": "inProgress", "items": []}}}),
                    &mut chat,
                    1906,
                    1,
                )
                .unwrap();
            let delivery_id = client.steer("Pause").unwrap();
            // The resumed test client assigns its first request number 20.
            let response = if refused {
                json!({"id": 20, "error": {"code": -32600, "message": "turn ended"}})
            } else {
                json!({"id": 20, "result": {"turnId": "finished-turn"}})
            };
            let pause = PendingMessage::Instruction {
                item: "pause".to_owned(),
                text: "Pause".to_owned(),
                recorded: true,
                prompt: None,
                dispatch_unknown: ProviderDispatchState::Unknown,
                carried: Vec::new(),
            };
            let later = PendingMessage::unsent("Later input".to_owned());
            assert!(chat.push_instruction_message_with_item(Some("pause"), "Pause"));
            // /bin/cat transports these exact frames in order. Polling waits
            // only for transport, never for a schedule-dependent outcome.
            for message in [
                json!({"method": "turn/completed", "params": {"threadId": "finished-thread",
                    "turn": {"id": "finished-turn", "status": "completed", "items": []}}}),
                json!({"id": 21, "result": {"turnId": "unrelated-turn"}}),
                response.clone(),
            ] {
                let AgentClient::Codex(codex) = &mut client else {
                    unreachable!()
                };
                codex
                    .process
                    .input
                    .send(encode_content_json(&message).unwrap(), false)
                    .unwrap();
            }
            let mut runner = test_agent_runner(agent_identity, client);
            runner.pending = VecDeque::from([pause, later.clone()]);
            runner.delivery_in_flight = Some(PendingDelivery {
                id: delivery_id,
                outbox_id: "pause".to_owned(),
                disposition: MessageDisposition::Steer,
                writer_written: true,
                provider_evidence: false,
                problem_reported: false,
            });
            runner.turn_epoch = 1;
            host.session.runner = Some(runner);
            host.session.store_pending_messages().unwrap();
            chat.status = ChatStatus::Waiting;
            let guard = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
            loop {
                host.session
                    .poll_agent(&mut chat, &mut AgentPollBudget::for_ui_turn(), false)
                    .unwrap();
                let runner = host.session.runner.as_ref().unwrap();
                if runner
                    .client
                    .delivery_evidence(Some(MessageDisposition::Steer), &response)
                    == ProviderDeliveryEvidence::None
                {
                    break;
                }
                assert!(
                    !seeddesk_test_seal::hang_guard::passed(guard),
                    "the response was not transported"
                );
                thread::yield_now();
            }
            let runner = host.session.runner.as_ref().unwrap();
            assert!(!runner.client.turn_active());
            assert!(
                runner.delivery_in_flight.is_none(),
                "the late response must settle its delivery"
            );
            assert_eq!(runner.pending.len(), if refused { 2 } else { 1 });
            if refused {
                assert_eq!(runner.pending[0].outbox_id(), Some("pause"));
                assert_eq!(
                    runner.pending[0].dispatch_state(),
                    ProviderDispatchState::Ready
                );
            }
            assert_eq!(
                runner.pending.back().unwrap().outbox_id(),
                later.outbox_id()
            );
            let queued = host
                .session
                .ownership
                .store
                .read_chat_queued(&identity)
                .unwrap();
            assert_eq!(
                queued.len(),
                runner.pending.len(),
                "the durable queue follows the correlated response"
            );
        }
    }

    fn pi_runner(
        host: &HostedChat,
        chat: &ConversationCore,
        command: std::process::Command,
    ) -> AgentRunner {
        let identity = AgentIdentity::of_chat(chat.agent, &host.session.workspace.identity)
            .unwrap()
            .unwrap();
        let process = AgentProcess::start(command, Backend::Pi).unwrap();
        let client = PiClient::test_pi_client(process, identity.model);
        test_agent_runner(identity, AgentClient::Pi(client))
    }

    fn pi_chat(chat_id: u64) -> (TempDir, HostedChat, ConversationCore) {
        let model = AgentModel::ALL
            .into_iter()
            .find(|model| model.backend() == Some(Backend::Pi))
            .expect("a Pi model is offered");
        test_hosted_single_chat_for(chat_id, model)
    }

    #[track_caller]
    fn poll_until(
        host: &mut HostedChat,
        chat: &mut ConversationCore,
        mut done: impl FnMut(&ConversationCore) -> bool,
    ) {
        let guard = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
        while !done(chat) {
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the provider's output was not taken up: {:?}",
                chat.status
            );
            host.session
                .poll_agent(chat, &mut AgentPollBudget::for_ui_turn(), false)
                .unwrap();
            thread::yield_now();
        }
    }

    /// A first start has no conversation to resume, and Pi explains on its error output alone
    /// why it cannot start.
    #[test]
    fn a_pi_that_cannot_start_says_why_and_speaks_of_resuming_only_when_it_resumed() {
        for resumed in [false, true] {
            let (_temporary, mut host, mut chat) = pi_chat(1907);
            let mut command = std::process::Command::new("/bin/sh");
            command.args([
                "-c",
                "echo \"Warning: No project session found with id '1'; creating a new session \
                 with that id.\" >&2; echo 'Error: Model \"local/gone\" not found.' >&2; exit 1",
            ]);
            let mut runner = pi_runner(&host, &chat, command);
            let AgentClient::Pi(client) = &mut runner.client else {
                unreachable!()
            };
            client.ready = false;
            client.resumed = resumed;
            host.session.runner = Some(runner);
            poll_until(&mut host, &mut chat, |chat| {
                matches!(chat.status, ChatStatus::Failed(_))
            });
            let ChatStatus::Failed(message) = &chat.status else {
                unreachable!()
            };
            assert!(
                message.contains("Pi could not start: Model \"local/gone\" not found."),
                "{message}"
            );
            assert_eq!(message.contains("resume"), resumed, "{message}");
        }
    }

    /// Compaction and a repeated failure come before any answer of the model service, so neither
    /// may say that it works again.
    #[test]
    fn only_a_pi_models_answer_ends_a_provider_wait() {
        let (_temporary, mut host, mut chat) = pi_chat(1908);
        let mut runner = pi_runner(&host, &chat, std::process::Command::new("/bin/cat"));
        runner.turn_epoch = 1;
        chat.fail_turn_for_usage(
            1,
            Backend::Pi,
            UsageLimitWindowKind::TransientError { attempts: 1 },
            "The model service is down.",
        );
        let say = |runner: &mut AgentRunner, message: Value| {
            let AgentClient::Pi(client) = &mut runner.client else {
                unreachable!()
            };
            client
                .process
                .input
                .send(encode_content_json(&message).unwrap(), false)
                .unwrap();
        };
        say(&mut runner, json!({"type": "agent_start"}));
        say(
            &mut runner,
            json!({"type": "compaction_start", "reason": "threshold"}),
        );
        host.session.runner = Some(runner);
        poll_until(&mut host, &mut chat, |chat| {
            chat.messages
                .iter()
                .any(|message| message.text.contains("summarizing"))
        });
        assert!(chat.usage_limit.is_some());
        say(
            host.session.runner.as_mut().unwrap(),
            json!({"type": "message_update", "assistantMessageEvent": {
                "type": "text_delta", "contentIndex": 0, "delta": "Here again.",
            }}),
        );
        poll_until(&mut host, &mut chat, |chat| {
            chat.messages
                .iter()
                .any(|message| message.text == "Here again.")
        });
        assert!(chat.usage_limit.is_none());
    }

    /// A tool explains silence for as long as it runs. A model service that never answers the
    /// next call is still noticed, and the rounds and retries Pi starts do not hide it.
    #[test]
    fn a_hung_model_service_is_noticed_once_pis_tool_has_ended() {
        let (_temporary, mut host, mut chat) = pi_chat(1909);
        let mut command = std::process::Command::new("/bin/sleep");
        command.arg("infinity");
        let mut runner = pi_runner(&host, &chat, command);
        runner.turn_epoch = 1;
        host.session.runner = Some(runner);
        chat.status = ChatStatus::Streaming;
        let silent_since = seeddesk_core::clock::behaviour()
            - AGENT_RESPONSE_STALL_TIMEOUT
            - Duration::from_secs(1);
        let after = |host: &mut HostedChat, chat: &mut ConversationCore, messages: &[Value]| {
            let runner = host.session.runner.as_mut().unwrap();
            for message in messages {
                runner
                    .client
                    .handle_message(message.clone(), chat, 1909, 1)
                    .unwrap();
            }
            runner.last_turn_activity_at = Some(silent_since);
            host.session
                .poll_agent(chat, &mut AgentPollBudget::for_ui_turn(), false)
                .unwrap();
            chat.status.clone()
        };
        let call = |kind: &str| {
            json!({"type": kind, "toolCallId": "call_1", "toolName": "bash",
                "args": {"command": "make check"}})
        };
        assert_eq!(
            after(
                &mut host,
                &mut chat,
                &[json!({"type": "agent_start"}), call("tool_execution_start")]
            ),
            ChatStatus::Streaming
        );
        assert_eq!(
            after(
                &mut host,
                &mut chat,
                &[
                    call("tool_execution_end"),
                    json!({"type": "turn_start"}),
                    json!({"type": "auto_retry_start", "attempt": 1, "maxAttempts": 3,
                        "delayMs": 2000, "errorMessage": "terminated"}),
                ]
            ),
            ChatStatus::Stalled
        );
    }

    /// Guards against false stall detection during long-running Claude tools (shell commands,
    /// gates, subagents); the stall clock must restart only after the last tool result returns.
    #[test]
    fn a_running_tool_explains_its_provider_silence() {
        let mut rig = HostTestRig::single_socket(1905, "i-1905-tools.sock");
        rig.install_claude_runner(9);
        let runtime = &mut rig.runtime;
        let silent_since = seeddesk_core::clock::behaviour()
            - AGENT_RESPONSE_STALL_TIMEOUT
            - Duration::from_secs(1);
        let deliver = |runtime: &mut ChatHostRuntime, message: Value| {
            let runner = runtime.host.session.runner.as_mut().expect("the live turn");
            runner
                .client
                .handle_message(message, &mut runtime.core, 1905, 9)
                .unwrap();
        };
        let poll = |runtime: &mut ChatHostRuntime, silent_since: Option<Instant>| {
            let runner = runtime.host.session.runner.as_mut().expect("the live turn");
            if silent_since.is_some() {
                runner.last_turn_activity_at = silent_since;
            }
            let mut budget = AgentPollBudget::for_ui_turn();
            runtime
                .host
                .session
                .poll_agent(&mut runtime.core, &mut budget, false)
                .unwrap();
        };

        deliver(
            runtime,
            json!({"type": "assistant", "parent_tool_use_id": null,
            "message": {"id": "answer", "content": [
                {"type": "tool_use", "id": "gate", "name": "Bash", "input": {"command": "make check"}}
            ]}}),
        );
        runtime.core.status = ChatStatus::Streaming;
        poll(runtime, Some(silent_since));
        assert!(
            matches!(runtime.core.status, ChatStatus::Streaming),
            "running a tool is not a stalled turn: {:?}",
            runtime.core.status
        );

        deliver(
            runtime,
            json!({"type": "user", "parent_tool_use_id": null,
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "gate", "content": "passed"}
            ]}}),
        );
        poll(runtime, None);
        assert!(
            matches!(runtime.core.status, ChatStatus::Streaming),
            "the silence counts from the tool's result, not from the call: {:?}",
            runtime.core.status
        );

        poll(runtime, Some(silent_since));
        assert!(
            matches!(runtime.core.status, ChatStatus::Stalled),
            "a silence after the last result is still reported: {:?}",
            runtime.core.status
        );
    }
}
